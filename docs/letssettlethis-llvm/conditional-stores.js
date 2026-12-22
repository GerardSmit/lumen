// The return before a write is pure. A failing guard or a path that
// mutates must execute the original once, including a throwing setter.
let writes = 0, visits = 0, seen = new Uint8Array(32)
const queue = []
function probe(index) {
  if (seen[index] === 0) {
    seen[index] = 1
    queue.push(index)
    visits++
  }
}
function maybe(skip, output, number) {
  if (skip) return number
  output[0] = number
  return -number
}
const target = { set 0(n) { writes++; if (n === 399) throw n } }
let result = 0, thrown
for (let i = 0; i < 400; i++) {
  probe(i & 31)
  try { result += maybe(i % 7 !== 0, target, i) } catch (e) { thrown = e }
}
seen = [0, 0, 0]
for (let i = 0; i < 70; i++) probe(i % 4)
console.log(JSON.stringify([writes, visits, result, thrown, queue, seen]))
