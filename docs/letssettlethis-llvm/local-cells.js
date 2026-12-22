const out = []
function samples(xs, k, reject = 0) {
  const { values } = xs
  const best = values.find(x => x > k)
  const read = () => best
  const pass = x => x >= best && !reject
  return [read, pass, () => values[0]]
}
const ys = {values: [3, 5, 9]}
const a = samples(ys, 4)
ys.values[0] = 8
const b = samples(ys, 2, 1)
out.push([a[0](), a[1](6), a[2](), b[0](), b[1](9)])
function mutable(value) {
  let x = value
  const read = () => x
  x += 2
  return {read, set(y) { x = y }}
}
const m = mutable(5)
out.push(m.read())
m.set(19)
out.push(m.read())
function branch(n) {
  const pair = {x: n, y: n * 2}
  const x = n > 0 ? pair.x : pair.y
  let factor
  if (n > 0) factor = 4
  const late = () => factor
  const y = () => x
  factor = 2
  return [late, y]
}
for (const n of [-2, 0, 7]) {
  const [late, read] = branch(n)
  out.push([late(), read()])
}
const closures = []
for (let i = 0; i < 4; ++i) {
  const f = () => i
  closures.push(f)
}
out.push(closures.map(f => f()))
console.log(JSON.stringify(out))
