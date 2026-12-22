// The last value can own data below the receiver. Both fallbacks retain evaluation order.
function point(a) { return a.world.center }
function assign(a) { a = a.world.center; return a }
const first = { x: 2, y: 7 }, second = { x: -3, y: 1 }
const s = { world: { center: first } }
const out = []
for (let i = 0; i < 10; ++i) {
  s.world.center = i % 2 ? first : second
  out.push(point(s) === s.world.center, assign(s))
}
let reads = 0
Object.defineProperty(s.world, "center", { get() { ++reads; return first } })
out.push(point(s), assign(s), reads)
Object.defineProperty(s, "world", { get() { ++reads; return { center: second } } })
out.push(point(s), reads)
function nested(v) {
  let total = 0
  for (let n = 0; n < v.length; ++n) {
    try { total += v[n].world.center.x } catch { --total }
  }
  return total
}
out.push(nested([{ world: { center: first } }, { world: { center: second } }, {}, s]))
out.push(assign({ world: { center: { x: 4, y: 5 } } }))
console.log(JSON.stringify(out))
