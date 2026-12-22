// A failed last step must resume on the current element, even after stores.
const out = []
function add(source, data) {
  let total = 0
  for (const i of source) {
    total += data[i]
    data[i] = data[i] + 1
  }
  return [total, Array.from(data)]
}
for (const source of [[], [0], [1, 0, 1], new Uint8Array([0, 1]), [1, 0, "0"]])
  out.push(add(source, new Int32Array([10, 4])))
const mixed = [0, 1, 1]
let reads = 0
Object.defineProperty(mixed, "2", { get() { ++reads; return 0 } })
out.push(add(mixed, new Int32Array([2, 4])), reads)
function rows(input, a) {
  let total = 0
  for (let i = 0; i < 50; ++i) {
    for (const k of input) {
      if (a[k] < 0) continue
      a[k] = a[k] + i
      total++
    }
  }
  return [total, Array.from(a)]
}
out.push(rows([0, 1, 2], new Int32Array([4, -1, 5])))
console.log(JSON.stringify(out))
