// More receiver layouts than there are polymorphic entries. Observe
// reordering, slot replacement and accessor side effects at the same sites.
const values = [
  {k: 1}, {a: 2, k: 3}, {k: 4, extra: 5}, {b: 6, c: 7, k: 8},
  {d: 9, e: 10, f: 11, k: 12}
]
function take(value) { return value.k }
function put(value, x) { value.k = x }
function total(value) { return value.k * 2 + 1 }
const result = []
let reads = 0, writes = 0
for (let i = 0; i < 120; i++) {
  if (i === 40) Object.defineProperty(values[2], "k", {
    get() { return 7 + ++reads }, set(v) { writes += v }, configurable: true
  })
  if (i === 70) delete values[1].k
  if (i === 80) Object.defineProperty(values[2], "k", {value: -5, writable:true})
  const v = values[i % (i < 25 ? 4 : 5)]
  result.push([take(v), total(v)])
  put(v, i)
}
console.log(JSON.stringify([result, reads, writes, values]))
