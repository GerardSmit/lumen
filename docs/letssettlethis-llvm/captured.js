// Alternate layout and closure identities at the same sites. Reading
// includes inherited fields and throwing getters after previous fast hits.
let anchor = { left: 3, right: -0 }
let factor = 2
function scale(x) { return x * factor + anchor.left }
function call(x) { return scale(x) * 2 }
function other(x) { return x + anchor.right }
const out = []
const a = anchor
const b = { right: 7, left: 9 }
for (let i = 0; i < 80; ++i) {
  anchor = i % 2 ? a : b
  out.push(call(i))
}
factor = -0.5
a.left = 27
out.push(call(4))
delete a.left
out.push(Number.isNaN(call(3)))
a.left = 6
out.push(call(5))
let count = 0
anchor = { get left() { count++; return 11 } }
out.push(call(-4), count)
anchor = { get left() { throw 'thrown' } }
try { out.push(call(10)) } catch (e) { out.push(e) }
anchor = Object.create({ left: 8 })
out.push(call(6))
anchor = b
const saved = scale
scale = other
out.push(call(1))
scale = saved
out.push(call(9))
function factories(obj) {
  const view = () => obj.n
  const get = () => obj
  return [view, get]
}
const object = { n: 1 }
const [read, same] = factories(object)
const readers = factories(object)
object.n = 77
out.push(read(), same() === object, readers[1]() === object, readers[0] !== read)
function edit(n) { return [() => ++n, () => n] }
const [inc, get] = edit(2)
out.push(inc(), get(), inc(), get())
console.log(JSON.stringify(out))
