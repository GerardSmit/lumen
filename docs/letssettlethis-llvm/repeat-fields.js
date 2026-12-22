// Reusing a layout hint must still perform each observable read.
function repeat(item, action) {
  const x = item.key, y = item.other
  action(item)
  return [x, y, item.key, item.key, item.other]
}
const out = []
const a = { key: 3, other: 12 }
for (let i = 0; i < 10; ++i) out.push(repeat(a, v => { v.key += 1 }))
let n = 0
out.push(repeat(a, v => { Object.defineProperty(v, "key", {
  configurable: true, get() { ++n; return n }
}) }))
out.push(repeat(a, v => { delete v.key }))
const child = Object.create({ key: 9 })
child.other = 29
out.push(repeat(child, v => { v.key = 45 }))
out.push(repeat(child, v => { delete v.key }))
function accepts(x) { return !x || x.code === "a" || x.code === "b" || x.code === "longer name" }
out.push([null, { code: "a" }, { code: "b" }, { code: "longer name" }, {}].map(accepts))
console.log(JSON.stringify([out, n]))
