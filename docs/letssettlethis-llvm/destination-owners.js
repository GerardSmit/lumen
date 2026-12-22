// A caller can use one result slot first for an object and then for a
// number. Keep other aliases alive across the operation and its bailout.
const out = []
const log = []
function lengthOf(x) { return x.length }
function read(pair, a, b) {
  let slot = pair
  out.push(slot.x)
  slot = a - b
  return slot
}
function work(values, n) {
  let r = values
  for (let i = 0; i < n; ++i) {
    const saved = r
    r = saved.length
    r = r * 2 - i
    out.push([r, saved[0]])
    r = [i + 1, i + 2]
  }
  return r
}
const original = [9, 6, 3]
const p = {x: 4, y: 5}
for (let i = 1; i < 17; ++i) out.push([lengthOf(original), read(p, i, 1.5)])
original.push(2)
out.push(lengthOf(original), lengthOf(new Int16Array(7)), lengthOf({get length() { log.push('len'); return 19 }}))
const b = { valueOf() { log.push('number'); return 3 } }
out.push(read(p, 14, b))
try { read(p, {valueOf() { throw 12 }}, 1) } catch (e) { log.push(e) }
out.push(work(original, 8), original, p, Object.is(read(p, -0, 0), -0))
console.log(JSON.stringify([out, log]))
