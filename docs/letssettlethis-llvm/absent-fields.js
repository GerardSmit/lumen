// A missing field is not an own undefined property or an inherited getter.
const o = { id: 1 }, p = { id: 2 }, bare = Object.create(null)
function read(x, name) {
  return [x.quantity ?? -1, x[name] ?? -2, name in x]
}
function sample() {
  return [read(o, "quantity"), read(p, "quantity"), read(bare, "quantity")]
}
const output = []
for (let i = 0; i < 12; ++i) output.push(sample())
o.quantity = undefined
p.quantity = 0
output.push(sample())
delete o.quantity
Object.prototype.quantity = 42
output.push(sample())
delete Object.prototype.quantity
output.push(sample())
let count = 0
const child = Object.create({ get quantity() { return ++count } })
output.push(read(child, "quantity"), count)
o.quantity = 30
output.push(sample())
console.log(JSON.stringify(output))
