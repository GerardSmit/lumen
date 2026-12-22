// Tracking follows backing storage. Fixed regions become entirely invalid
// when too short and become visible again after growth. Include odd sizes.
const buf = new ArrayBuffer(16, {maxByteLength: 40})
const other = new ArrayBuffer(8)
const t = new Uint16Array(buf, 4)
const f = new Uint16Array(buf, 4, 4)
const a = t.subarray(1)
const b = t.subarray(1, 3)
const c = t.slice(1)
t.set([123, 456, 789, 901])
const status = [buf.resizable, buf.maxByteLength, other.resizable, other.maxByteLength]
for (const n of [16, 10, 0, 5, 15, 23, 40]) {
  buf.resize(n)
  status.push([buf.byteLength, buf.maxByteLength, t.length, f.length, a.length, b.length, c.length,
    t.byteOffset, f.byteOffset, t[0], a[1], f[2], c[1]])
}
try { other.resize(7); status.push(false) } catch (e) { status.push(true) }
try { buf.resize(41); status.push(false) } catch (e) { status.push(true) }
console.log(JSON.stringify(status))
