// The original typed array is the callback receiver argument. Map
// converts its result immediately. Aliases see subsequent replacements.
const log = []
const a = new Uint16Array([3, 5, 6, 8])
const alias = new Uint16Array(a.buffer)
const mapped = a.map(function (x, i, whole) {
  log.push([i, x, whole === a, this.n])
  if (i === 0) alias[1] = 9
  return {valueOf() { log.push("convert"); if (i === 1) alias[2] = 12; return x * 2 + 65536 }}
}, {n: 10})
const filtered = a.filter((v, i, whole) => {
  if (i === 0) whole[3] = 2
  return v >= 3
})
const sum = a.reduceRight((s, v, i, whole) => {
  log.push([v, i, whole === a])
  if (i === 3) alias[1] = 14
  return s + v
}, 0)
const first = a.findIndex((v, i) => { if (!i) a[1] = 23; return v === 23 })
const last = a.findLast((v, i) => { if (i === 3) a[2] = 42; return v === 42 })
const buf = new ArrayBuffer(4, {maxByteLength: 12})
const grow = new Uint8Array(buf)
grow.set([3, 5, 7, 9])
const resized = []
grow.forEach((v, i, original) => {
  resized.push([i, v, v === undefined, original === grow])
  if (i === 0) buf.resize(2)
  if (i === 2) { buf.resize(9); grow[3] = 17 }
})
console.log(JSON.stringify([log, Array.from(mapped), Array.from(filtered), sum, first, last, resized]))
