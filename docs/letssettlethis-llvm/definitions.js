// A field can change from hidden to enumerable or from an accessor
// to ordinary data. A prior shape must never supply the wrong receiver.
let pushes = 0
const proto = { set k(v) { pushes += v } }
function write(first, k) {
  return { __proto__: proto, ...first, k, [k % 2 ? 't' : 'v']: k + 1, k: k + 2 }
}
const a = { a: 4, u: 7 }, b = { b: 3, a: 9, k: 7 }
let total = 0
for (let i = 0; i < 140; i++) {
  const x = write(i % 3 ? a : b, i)
  total += x.k + x.a + (x.t ?? x.v)
}
const other = { get k() { throw Error('replaced') }, ...b }
const r = write(other, 11)
Object.defineProperty(r, 'k', {value: 20, enumerable: false, configurable: true})
const hidden = { ...r }
Object.defineProperty(r, 'k', {value: 21, enumerable: true, configurable: true})
console.log(JSON.stringify([total, pushes, other.k, hidden, Object.keys(r), { ...r }]))
