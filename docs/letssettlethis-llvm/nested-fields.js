// Vary the shape, property type and owner after the original sites
// have learned numeric values. No getter or coercion may run twice.
let palette = {enabled: true, colors: {amount: 0.125, shadow: 3}}
let reads = 0, converts = 0
const result = []
function intensity(scale) {
  if (!palette.enabled) return 0
  const c = palette.colors
  return scale * (scale > 0 ? c.amount : c.shadow)
}
function offset(p, i) {
  const origin = p.center
  return origin.x * p.samples[i] - origin.y
}
function test() {
  for (const x of [3, -7, 0, 0.5, 1]) {
    try { result.push(intensity(x)) } catch (e) { result.push("caught") }
  }
}
for (let i = 0; i < 10; i++) test()
palette.colors = {shadow: 4, amount: 0.25}
test()
palette.enabled = false
Object.defineProperty(palette, "colors", {
  configurable: true,
  get() {
    reads++
    return {get amount() { reads++; return 0.75 }, shadow: "6"}
  }
})
test()
palette.enabled = true
test()
palette = {enabled: true, colors: {amount: {valueOf() { converts++; return 7 }}, shadow: 0.25}}
test()
palette.colors = null
test()
const p = {center: {x: 4, y: 1}, samples: [2, 4]}
for (let i = 0; i < 40; i++) result.push(offset(p, i & 1))
p.samples[1] = {valueOf() { converts++; return 11 }}
result.push(offset(p, 1))
p.center = {get x() { reads++; return 14 }, y: 2}
result.push(offset(p, 1))
console.log(JSON.stringify([result, reads, converts]))
