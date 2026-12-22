// The same dynamic keys visit different layouts, a deleted property,
// a getter, a prototype and a stored undefined. Alternate with . reads.
const one = {ore: 3, supplyTotal: 7}
const two = {supplyTotal: 11, ore: 17}
const proto = {ore: 19, supplyTotal: 23}
const inherited = Object.create(proto)
inherited.supplyTotal = 29
const own = {ore: undefined, supplyTotal: 31}
let reads = 0
const accessor = {get ore() { reads++; return reads * 3 }, supplyTotal: 37}
const records = [one, two, inherited, own, accessor]
const output = []
for (let i = 0; i < 80; i++) {
  if (i === 17) delete one.ore
  if (i === 37) one.ore = 113
  if (i === 46) proto.ore = 109
  if (i === 57) Object.defineProperty(two, "ore", {get() { return ++reads }})
  const key = i & 1 ? "ore" : "supplyTotal"
  const row = records[i % records.length]
  output.push([row[key], row.ore, row[key], row.supplyTotal, key in row])
}
console.log(JSON.stringify([output, reads]))
