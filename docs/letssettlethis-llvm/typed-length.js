// The same site must recheck the prototype, own fields and backing extent.
// The upper loop bound is separate from the property under test.
function inspect(view) {
  let total = 0
  for (let i = 0; i < 7; i++) total += view.length
  return total
}
const a = new Uint8Array(4)
const b = new Uint8Array(11)
const result = [inspect(a), inspect(b), inspect([1, 2, 3])]
let reads = 0
Object.defineProperty(a, "length", {configurable: true, get() { reads++; return 17 }})
result.push(inspect(a), reads, inspect(b))
const proto = Uint8Array.prototype
Object.defineProperty(proto, "length", {configurable: true, get() { reads++; return 20 }})
result.push(inspect(a), inspect(b), reads, inspect(new Float64Array(6)))
delete proto.length
delete a.length
result.push(inspect(a), inspect(b), reads)
const buffer = new ArrayBuffer(16, {maxByteLength: 48})
const fixed = new Uint16Array(buffer, 4, 6)
const tracking = new Uint16Array(buffer, 4)
for (const n of [16, 10, 4, 0, 19, 32]) {
  buffer.resize(n)
  result.push([inspect(fixed), inspect(tracking)])
}
console.log(JSON.stringify(result))
