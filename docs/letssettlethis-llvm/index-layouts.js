// Dynamic keyed reads need their current key and the current shape.
// Changing values, physical order, prototypes or a descriptor must be visible.
const log = []
const a = { metal: 4, somethingLong: 7 }
const b = { somethingLong: 13, metal: 18 }
const prototype = { metal: 22 }
const c = Object.create(prototype)
c.metal = 24
const symbol = Symbol('metal')
const d = { [symbol]: 35, metal: 36 }
function read(o, k) { return o[k] }
const records = [a, b, c, d]
const keys = ['metal', 'somethingLong', 'absent', symbol]
for (let i = 0; i < 80; i++) {
  if (i === 30) delete c.metal
  if (i === 55) Object.defineProperty(b, 'metal', {get() { return this.somethingLong + 7 }, configurable: true})
  if (i === 62) Object.defineProperty(b, 'metal', {value: 88})
  a.metal++
  for (const o of records) for (const k of keys) log.push(read(o, k))
}
log.push(read(a, { toString() { return 'somethingLong' } }), read(d, symbol))
console.log(JSON.stringify(log))
