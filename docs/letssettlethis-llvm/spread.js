// Compare data-property definition with ordinary assignment. Observe
// accessor order, deoptimization and the lifetime of a copied child.
const events = []
const proto = {
  set x(value) { events.push(['inherited', value]) },
}
const source = { x: 2, y: 3, z: { n: 9 } }
function copy(frame, w) { return { ...frame, w, h: w * frame.y / frame.x, x: -0 } }
let n = 0
for (let i = 0; i < 80; i++) {
  const part = copy(source, i)
  n += part.h + part.z.n
  part.y = -1
  if (part.z !== source.z || !Object.is(part.x, -0) || source.y !== 3) throw Error('alias')
}
const first = { __proto__: proto, ...source }
const other = Object.create(proto)
Object.assign(other, source)
const getter = {
  get a() { events.push('a'); delete this.c; return 10 },
  get b() { events.push('b'); return 20 },
  c: 30,
}
const { b, ...rest } = getter
const symbol = Symbol('token')
const more = { x: 1, [symbol]: 42, [5]: 'high', [2]: 'low' }
Object.defineProperty(more, 'hidden', { value: 8, enumerable: false })
const late = { ...more }
const sparse = [1,,3]
const array = { ...sparse, ...new Uint8Array([5, 6]), ...'z' }
let x = { a: 1, b: 2 }
const into = { set a(v) { x.b = v + 80 } }
Object.assign(into, x)
console.log(JSON.stringify([events, n, Object.keys(first), first.x, Object.hasOwn(other, 'x'),
  b, rest, Object.keys(late), late[symbol], late.hidden, array, into.b]))
