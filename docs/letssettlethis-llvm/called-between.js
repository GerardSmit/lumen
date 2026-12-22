// The method read is after the pure computation and before the
// projected field reads. Accessors and replacement methods stay live.
const out = []
const log = []
function pair(a, b) { return { left: a - b, right: a + b } }
function combine(on, a, b) {
  const value = pair(a, b)
  return 3 + 0.25 * on.mix(value.left, value.right)
}
function mix(x, y) { return this.scale * x + y }
const o = { scale: 2, mix }
for (let i = 0; i < 160; i++) {
  if (i === 34) o.mix = (x, y) => y - x
  if (i === 54) Object.defineProperty(o, 'mix', {
    configurable: true, get() { log.push(i); return mix }
  })
  if (i === 74) Object.defineProperty(o, 'mix', { value: mix, writable: true })
  if (i === 104) o.mix = () => { throw 'new target' }
  if (i === 124) o.mix = mix
  const x = i === 142 ? { valueOf() { log.push('coerce'); return 3 } } : i + 0.5
  try { out.push(combine(o, x, -i)) } catch (e) { out.push(e) }
}
console.log(JSON.stringify([out, log]))
