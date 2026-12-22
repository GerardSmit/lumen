// The value actually read from the namespace decides the call, even
// when argument evaluation or an accessor changes its next value.
function round(x) { return Math.floor(x) + Math.ceil(-x) }
function mul(x, y) { return Math.imul(x, y) }
function sum(x, y) { return Math.max(x, y, -3) + Math.min(y, x, 9) }
const out = []
const log = []
const floor = Math.floor
const ceil = Math.ceil
for (let i = 0; i < 128; i++) {
  if (i === 12) Math.floor = ceil
  if (i === 22) Math.floor = x => 3 + x
  if (i === 35) Math.floor = floor
  if (i === 47) Object.defineProperty(Math, 'floor', {
    configurable: true, get() { log.push('read'); return floor }
  })
  if (i === 52) Object.defineProperty(Math, 'floor', { value: floor, writable: true })
  const x = i === 68 ? { valueOf() { log.push('coerce'); return 3.75 } } : i - 4.25
  const y = i === 81 ? NaN : i === 98 ? Infinity : -i
  out.push(round(x), sum(x, y), mul(y, i + 0.125))
}
function change() { Math.floor = ceil; return 1.75 }
out.push(Math.floor(change()), Math.floor(-2.2))
Math.floor = floor
for (const x of [-0, 0, 0.25, 1.25, 2 ** 84, -Infinity, NaN]) {
  out.push(1 / Math.min(x, 0) === -Infinity, 1 / Math.max(x, -0) === Infinity)
}
console.log(JSON.stringify([out, log]))
